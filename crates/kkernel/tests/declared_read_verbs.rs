//! Every verb a pack declares to keep the caller's default read set when a call names a
//! namespace (ADR-007, declared verbs), across the packs kkernel links by default. Declaring a
//! verb changes this list, so a declaration is always a visible change to this file.

use khive_runtime::pack::{PackRegistry, VerbRegistryBuilder};
use khive_runtime::{KhiveRuntime, RuntimeConfig};
use kkernel as _;
#[path = "support/linked_packs.rs"]
mod linked_packs;

// Link every default pack crate so its `inventory::submit!` block runs in this test binary.
#[allow(unused_imports)]
#[cfg(feature = "pack-blob")]
use khive_pack_blob::BlobPack as _;
#[allow(unused_imports)]
#[cfg(feature = "pack-brain")]
use khive_pack_brain::BrainPack as _;
#[allow(unused_imports)]
#[cfg(feature = "pack-charter")]
use khive_pack_charter::CharterPack as _;
#[allow(unused_imports)]
#[cfg(feature = "pack-code")]
use khive_pack_code::CodePack as _;
#[allow(unused_imports)]
#[cfg(feature = "pack-comm")]
use khive_pack_comm::CommPack as _;
#[allow(unused_imports)]
#[cfg(feature = "pack-exec")]
use khive_pack_exec::ExecPack as _;
#[allow(unused_imports)]
#[cfg(feature = "pack-forms")]
use khive_pack_forms::FormsPack as _;
#[allow(unused_imports)]
#[cfg(feature = "pack-git")]
use khive_pack_git::GitPack as _;
#[allow(unused_imports)]
#[cfg(feature = "pack-gtd")]
use khive_pack_gtd::GtdPack as _;
#[allow(unused_imports)]
use khive_pack_kg::KgPack as _;
#[allow(unused_imports)]
#[cfg(feature = "pack-knowledge")]
use khive_pack_knowledge::KnowledgePack as _;
#[allow(unused_imports)]
#[cfg(feature = "pack-memory")]
use khive_pack_memory::MemoryPack as _;
#[allow(unused_imports)]
#[cfg(feature = "pack-operation")]
use khive_pack_operation::OperationPack as _;
#[allow(unused_imports)]
#[cfg(feature = "pack-projects")]
use khive_pack_projects::ProjectsPack as _;
#[allow(unused_imports)]
#[cfg(feature = "pack-schedule")]
use khive_pack_schedule::SchedulePack as _;
#[allow(unused_imports)]
#[cfg(feature = "pack-session")]
use khive_pack_session::SessionPack as _;
#[allow(unused_imports)]
#[cfg(feature = "pack-tool")]
use khive_pack_tool::ToolPack as _;
#[allow(unused_imports)]
#[cfg(feature = "pack-workspace")]
use khive_pack_workspace::WorkspacePack as _;

/// The declared verbs, sorted. A change here names the verb in its own pull request, with the
/// ADR-007 arms run for it.
const DECLARED: &[&str] = &[
    "operation.approve",
    "operation.bind",
    "operation.check",
    "operation.conform",
    "operation.contract",
    "operation.frontier",
    "operation.import_records",
    "operation.list",
    "operation.open",
    "operation.propose",
    "operation.record",
    "operation.replay",
    "operation.resolve",
    "operation.trace",
    "operation.traces",
];

#[test]
fn the_declared_verbs_across_the_default_packs_are_exactly_the_listed_ones() {
    let discovered = PackRegistry::discovered_names();
    let covered = linked_packs::linked_packs();
    for pack in &covered {
        assert!(
            discovered.contains(&pack.as_str()),
            "pack {pack} is not linked into this test: {discovered:?}"
        );
    }
    let runtime = KhiveRuntime::new(RuntimeConfig {
        db_path: None,
        embedding_model: None,
        additional_embedding_models: vec![],
        ..RuntimeConfig::default()
    })
    .expect("runtime");
    let names: Vec<String> = discovered.into_iter().map(str::to_string).collect();
    let mut builder = VerbRegistryBuilder::new();
    PackRegistry::register_packs(&names, runtime, &mut builder).expect("packs register");
    let registry = builder.build_metadata().expect("pack metadata build");
    let expected = if cfg!(feature = "pack-operation") {
        DECLARED
    } else {
        &[]
    };
    assert_eq!(registry.default_read_verbs(), expected);
}
